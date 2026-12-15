//! A generator for a proof app: a One app with N routes, written the same way for the same seed.
//!
//! Two kinds of file in it:
//!
//! - Twelve fixed routes, one for each kind (a home page, a route group, a nested layout, a dynamic segment
//!   with a dotted value, a catch-all, a platform file with a `.native` file beside it, Tailwind classes with
//!   uniwind themes, an image and a font, `FERROBASE_PUBLIC_` values, a local package) and a `+not-found`.
//! - Filler routes (N minus twelve): sections of ten pages, each section in a route group and with its own
//!   layout, each page with three of the twenty shared components and two modules of the `lib/` graph. The
//!   seed chooses the imports and the Tailwind classes.
//!
//! The generator uses no clock and no file system order: the bytes of a tree depend on `Spec` only. The
//! tree has no `node_modules`; [`link_node_modules`] adds one that points at installed packages, so that no
//! install runs for a generated app.
//!
//! Used by `tests/proof.rs`, `crates/ferrobase/tests/build_numbers.rs` and `examples/generate_app.rs`
//! (through `#[path]`), so every public item here is used by each of them.
use std::{
    io,
    path::{Path, PathBuf},
};

/// The routes that each have one fixed kind. A `Spec` has at least this many routes.
pub const KIND_ROUTES: usize = 12;

/// The shared components: `lib/components/c00.tsx` to `c19.tsx`.
pub const COMPONENTS: usize = 20;

/// The modules of the `lib/` graph: `lib/m00.ts` to `m09.ts`.
const LIB_MODULES: usize = 10;

/// The pages in one filler section.
const SECTION_SIZE: usize = 10;

/// The text of `FERROBASE_PUBLIC_GREETING` in the `.env` of the app.
pub const PUBLIC_GREETING: &str = "hello from the generated app";

/// The start of the value of the private name in the `.env` of the app: no output file has it.
pub const PRIVATE_PREFIX: &str = "private-token-";

/// What to generate.
#[derive(Debug, Clone, Copy)]
pub struct Spec {
    /// The number of routes: pages, not layouts. At least [`KIND_ROUTES`].
    pub routes: usize,
    /// The seed of the choices (imports and classes).
    pub seed: u64,
}

/// A path under the app, and the bytes of the file.
pub type File = (String, Vec<u8>);

/// A small generator of numbers (SplitMix64): the same seed gives the same numbers on every platform.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number below `n` (`n` is more than 0).
    fn below(&mut self, n: usize) -> usize {
        let n = u64::try_from(n).expect("a usize fits in a u64");
        usize::try_from(self.next() % n).expect("a number below a usize fits in a usize")
    }
}

const COLORS: [&str; 6] = ["red", "blue", "green", "amber", "slate", "teal"];
const SHADES: [&str; 3] = ["500", "600", "700"];

/// The classes of a box: a background, padding and a radius.
fn box_classes(rng: &mut Rng) -> String {
    let color = COLORS[rng.below(COLORS.len())];
    let shade = SHADES[rng.below(SHADES.len())];
    let padding = rng.below(4) + 1;
    let radius = ["rounded-md", "rounded-lg", "rounded-xl"][rng.below(3)];
    format!("p-{padding} bg-{color}-{shade} {radius}")
}

/// `template` with each `@name@` in `pairs` replaced.
fn fill(template: &str, pairs: &[(&str, &str)]) -> String {
    let mut text = template.to_string();
    for (name, value) in pairs {
        text = text.replace(&format!("@{name}@"), value);
    }
    text
}

fn push(files: &mut Vec<File>, path: &str, bytes: impl Into<Vec<u8>>) {
    files.push((path.to_string(), bytes.into()));
}

const PIXEL_PNG: &[u8] = include_bytes!("../fixture-css/app/pixel.png");
const BG_PNG: &[u8] = include_bytes!("../fixture-css/app/bg.png");
const FONT_WOFF2: &[u8] = include_bytes!("GeistMono-Regular.woff2");
/// The manifest of the package, with no import (the generated tree has no `node_modules`).
const NOTES_MANIFEST: &str =
    "export default { name: 'notes', version: '1.0.0', description: 'Test package notes', peerVersions: { ferrobase: '*' } }\n";
const NOTES_SCHEMA: &str = include_str!("../fixture-routes/packages/notes/schema.ts");
const NOTES_MIGRATION: &str = include_str!("../fixture-routes/packages/notes/migrations/0001_init.sql");
const NOTES_SEQ_MIGRATION: &str = include_str!("../fixture-routes/packages/notes/migrations/0002_seq.sql");

/// Every file of the app, in a fixed order.
///
/// # Panics
///
/// When `spec.routes` is less than [`KIND_ROUTES`].
#[must_use]
pub fn app_files(spec: &Spec) -> Vec<File> {
    assert!(spec.routes >= KIND_ROUTES, "a proof app has at least {KIND_ROUTES} routes");
    let mut rng = Rng(spec.seed);
    let mut files = Vec::new();
    fixed_files(&mut files, spec.seed);
    shared_files(&mut files, &mut rng);
    for index in 0..spec.routes - KIND_ROUTES {
        filler_files(&mut files, index, &mut rng);
    }
    files
}

/// The package, the stylesheets, the assets and the twelve fixed routes.
fn fixed_files(files: &mut Vec<File>, seed: u64) {
    push(
        files,
        "package.json",
        "{\n    \"name\": \"generated-app\",\n    \"private\": true,\n    \"version\": \"0.0.0\",\n    \"type\": \"module\",\n    \
         \"uniwind\": {\n        \"extraThemes\": [\"ocean\", \"forest\"]\n    },\n    \"dependencies\": {\n        \
         \"tailwindcss\": \"4.3.5\",\n        \"uniwind\": \"1.14.0\"\n    }\n}\n",
    );
    push(files, ".env", format!("FERROBASE_PUBLIC_GREETING={PUBLIC_GREETING}\nPRIVATE_VALUE={PRIVATE_PREFIX}{seed}-value\n"));
    push(files, "public/hello.txt", "hello from public\n");
    push(files, "lib/media/pixel.png", PIXEL_PNG);
    push(files, "lib/media/bg.png", BG_PNG);
    push(files, "lib/media/fixture.woff2", FONT_WOFF2);
    push(files, "packages/notes/manifest.ts", NOTES_MANIFEST);
    push(files, "packages/notes/schema.ts", NOTES_SCHEMA);
    push(files, "packages/notes/migrations/0001_init.sql", NOTES_MIGRATION);
    push(files, "packages/notes/migrations/0002_seq.sql", NOTES_SEQ_MIGRATION);
    push(
        files,
        "global.css",
        "@import 'tailwindcss';\n@import 'uniwind';\n\n/* Two themes of the app's own beside uniwind's light and dark. */\n@layer theme {\n    :root {\n        \
         @variant light {\n            --color-surface: #ffffff;\n            --color-ink: #111827;\n        }\n        \
         @variant dark {\n            --color-surface: #0b0f19;\n            --color-ink: #f3f4f6;\n        }\n        \
         @variant ocean {\n            --color-surface: #0a3d62;\n            --color-ink: #e0f2fe;\n        }\n        \
         @variant forest {\n            --color-surface: #14532d;\n            --color-ink: #dcfce7;\n        }\n    }\n}\n",
    );
    push(
        files,
        "lib/plain.css",
        "@font-face {\n    font-family: 'ProofFont';\n    src: url('./media/fixture.woff2') format('woff2');\n}\n\n\
         .proof-font {\n    font-family: 'ProofFont', sans-serif;\n}\n\n\
         .plain-box {\n    margin-left: 7px;\n    background-image: url('./media/bg.png');\n}\n",
    );
    push(files, "app/_layout.tsx", ROOT_LAYOUT);
    push(files, "app/+not-found.tsx", page("MARKER_NOT_FOUND", ""));
    push(files, "app/index.tsx", HOME);
    push(files, "app/(info)/about.tsx", page("MARKER_ABOUT_PAGE", ""));
    push(files, "app/users/_layout.tsx", layout("MARKER_USERS_LAYOUT"));
    push(files, "app/users/index.tsx", page("MARKER_USERS_INDEX", ""));
    push(files, "app/users/[id].tsx", PARAM_PAGE.replace("@NAME@", "id").replace("@MARKER@", "MARKER_USER_PAGE"));
    push(files, "app/files/[...rest].tsx", FILES_PAGE);
    push(files, "app/platform.tsx", page("MARKER_PLATFORM_DEFAULT", ""));
    push(files, "app/platform.web.tsx", page("MARKER_PLATFORM_WEB", ""));
    push(files, "app/platform.native.tsx", page("MARKER_PLATFORM_NATIVE", ""));
    push(files, "app/styled.tsx", STYLED);
    push(files, "app/media.tsx", MEDIA);
    push(files, "app/env.tsx", ENV_PAGE);
    push(files, "app/pkg.tsx", PKG_PAGE);
    push(files, "app/docs/_layout.tsx", layout("MARKER_DOCS_LAYOUT"));
    push(files, "app/docs/index.tsx", page("MARKER_DOCS_INDEX", ""));
    push(files, "app/docs/[slug].tsx", PARAM_PAGE.replace("@NAME@", "slug").replace("@MARKER@", "MARKER_DOC_PAGE"));
}

/// A page with a marker text and `extra` lines in its view.
fn page(marker: &str, extra: &str) -> String {
    fill(
        "import { Text, View } from 'react-native'\n\nexport default function Page() {\n    return (\n        <View>\n            <Text>@MARKER@</Text>\n@EXTRA@        </View>\n    )\n}\n",
        &[("MARKER", marker), ("EXTRA", extra)],
    )
}

/// A layout with a marker text and a `Slot`.
fn layout(marker: &str) -> String {
    fill(
        "import { Slot } from 'one'\nimport { Text, View } from 'react-native'\n\nexport default function Layout() {\n    return (\n        <View>\n            <Text>@MARKER@</Text>\n            <Slot />\n        </View>\n    )\n}\n",
        &[("MARKER", marker)],
    )
}

const ROOT_LAYOUT: &str = r"import '../global.css'
import '../lib/plain.css'
import { Link, Slot } from 'one'
import { Text, View } from 'react-native'

export default function RootLayout() {
    return (
        <View className='bg-surface' testID='root'>
            <Text>MARKER_ROOT_LAYOUT</Text>
            <View>
                <Link href='/'>home</Link>
                <Link href='/about'>about</Link>
                <Link href='/users'>users</Link>
                <Link href='/users/42'>user 42</Link>
                <Link href='/users/john.doe'>user john.doe</Link>
                <Link href='/files/a/b/c'>files</Link>
                <Link href='/platform'>platform</Link>
                <Link href='/styled'>styled</Link>
                <Link href='/media'>media</Link>
                <Link href='/env'>env</Link>
                <Link href='/pkg'>pkg</Link>
                <Link href='/docs'>docs</Link>
                <Link href='/docs/intro'>doc intro</Link>
            </View>
            <Slot />
        </View>
    )
}
";

const HOME: &str = r"import { Text, View } from 'react-native'
import { Gallery } from '../lib/components/gallery'

export default function HomePage() {
    return (
        <View>
            <Text>MARKER_HOME_PAGE</Text>
            <Gallery />
        </View>
    )
}
";

const PARAM_PAGE: &str = r"import { useParams } from 'one'
import { Text, View } from 'react-native'

export default function ParamPage() {
    const { @NAME@ } = useParams<{ @NAME@: string }>()
    return (
        <View>
            <Text>@MARKER@ @NAME@={@NAME@}</Text>
        </View>
    )
}
";

const FILES_PAGE: &str = r"import { useParams } from 'one'
import { Text, View } from 'react-native'

export default function FilesPage() {
    const { rest } = useParams<{ rest: string | string[] }>()
    const text = Array.isArray(rest) ? rest.join('/') : rest
    return (
        <View>
            <Text>MARKER_FILES_PAGE rest={text}</Text>
        </View>
    )
}
";

const STYLED: &str = r"import { Pressable, Text, View } from 'react-native'
import { Uniwind } from 'uniwind'

const themes = ['light', 'dark', 'ocean', 'forest'] as const

export default function StyledPage() {
    return (
        <View className='bg-surface p-4 md:p-8' testID='surface'>
            <Text className='text-ink font-bold dark:text-yellow-300 ocean:underline forest:italic' testID='title'>
                MARKER_STYLED_PAGE
            </Text>
            {themes.map((theme) => (
                <Pressable key={theme} testID={`theme-${theme}`} onPress={() => Uniwind.setTheme(theme)}>
                    <Text>{theme}</Text>
                </Pressable>
            ))}
        </View>
    )
}
";

const MEDIA: &str = r"import pixel from '../lib/media/pixel.png'

// An image from code, and a font, an image and a margin from plain CSS (`lib/plain.css`).
export default function MediaPage() {
    return (
        <div>
            <div data-testid='font-text' className='proof-font'>MARKER_MEDIA_PAGE</div>
            <img data-testid='pixel' src={pixel} width={8} height={8} />
            <div data-testid='plain-box' className='plain-box'>plain</div>
        </div>
    )
}
";

const ENV_PAGE: &str = r"import { Text, View } from 'react-native'

export default function EnvPage() {
    return (
        <View>
            <Text testID='process'>{`process=${process.env.FERROBASE_PUBLIC_GREETING}`}</Text>
            <Text testID='meta'>{`meta=${import.meta.env.FERROBASE_PUBLIC_GREETING}`}</Text>
            <Text testID='tag'>{`tag=${process.env.FERROBASE_PUBLIC_BUILD_TAG}`}</Text>
            <Text testID='hidden'>{`hidden=${String(process.env.PRIVATE_VALUE)}`}</Text>
        </View>
    )
}
";

const PKG_PAGE: &str = r"import { Text, View } from 'react-native'
import schema from '../packages/notes/schema'

export default function PkgPage() {
    return (
        <View>
            <Text>MARKER_PKG_PAGE</Text>
            <Text testID='collection'>{`collection=${schema.notes.name}`}</Text>
        </View>
    )
}
";

/// The `lib/` module graph and the shared components.
fn shared_files(files: &mut Vec<File>, rng: &mut Rng) {
    for k in 0..LIB_MODULES {
        let text = if k == 0 {
            "export function m00(n: number): number {\n    return n + 1\n}\n".to_string()
        } else {
            // Each module imports the one before it, and a second one that the seed chooses.
            let mut deps = vec![k - 1];
            if k >= 2 {
                let second = rng.below(k - 1);
                deps.push(second);
            }
            let imports: String = deps.iter().map(|d| format!("import {{ m{d:02} }} from './m{d:02}'\n")).collect();
            let sum: String = deps.iter().map(|d| format!("m{d:02}(n) + ")).collect();
            format!("{imports}\nexport function m{k:02}(n: number): number {{\n    return {sum}{k}\n}}\n")
        };
        push(files, &format!("lib/m{k:02}.ts"), text);
    }
    let mut gallery_imports = String::new();
    let mut gallery_items = String::new();
    for k in 0..COMPONENTS {
        let dep = rng.below(LIB_MODULES);
        let classes = box_classes(rng);
        let text = fill(
            "import { Text, View } from 'react-native'\nimport { m@DEP@ } from '../m@DEP@'\n\nexport function C@K@({ label }: { label: string }) {\n    return (\n        <View className='@CLASSES@'>\n            <Text className='text-white font-bold'>{`${label} C@K@ ${m@DEP@(@N@)}`}</Text>\n        </View>\n    )\n}\n",
            &[("K", &format!("{k:02}")), ("DEP", &format!("{dep:02}")), ("CLASSES", &classes), ("N", &k.to_string())],
        );
        push(files, &format!("lib/components/c{k:02}.tsx"), text);
        gallery_imports.push_str(&format!("import {{ C{k:02} }} from './c{k:02}'\n"));
        gallery_items.push_str(&format!("            <C{k:02} label='gallery' />\n"));
    }
    push(
        files,
        "lib/components/gallery.tsx",
        format!(
            "import {{ View }} from 'react-native'\n{gallery_imports}\nexport function Gallery() {{\n    return (\n        <View>\n{gallery_items}        </View>\n    )\n}}\n"
        ),
    );
}

/// One filler page, and the layout of its section when it is the first page of the section.
fn filler_files(files: &mut Vec<File>, index: usize, rng: &mut Rng) {
    let section = index / SECTION_SIZE;
    let position = index % SECTION_SIZE;
    let dir = format!("app/(g{})/section-{section:03}", section % 4);
    if position == 0 {
        push(files, &format!("{dir}/_layout.tsx"), layout(&format!("MARKER_LAYOUT_S{section:03}")));
    }
    // The last page of a section is a dynamic segment.
    let (name, params) = if position == SECTION_SIZE - 1 { ("[id]".to_string(), true) } else { (format!("page-{position}"), false) };
    let picks: Vec<usize> = (0..3).map(|_| rng.below(COMPONENTS)).collect();
    let module = rng.below(LIB_MODULES);
    let classes = box_classes(rng);
    let imports: String = picks
        .iter()
        .enumerate()
        .map(|(i, c)| format!("import {{ C{c:02} as Item{i} }} from '../../../lib/components/c{c:02}'\n"))
        .collect();
    let params_import = if params { "import { useParams } from 'one'\n" } else { "" };
    let params_use = if params { "    const { id } = useParams<{ id: string }>()\n" } else { "" };
    let suffix = if params { " id={id}" } else { "" };
    let text = fill(
        "@PARAMS_IMPORT@import { Text, View } from 'react-native'\n@IMPORTS@import { m@M@ } from '../../../lib/m@M@'\n\nexport default function Page() {\n@PARAMS_USE@    return (\n        <View className='@CLASSES@'>\n            <Text className='text-lg font-bold'>{`MARKER_PAGE_S@S@_P@P@@SUFFIX@ ${m@M@(@P@)}`}</Text>\n            <Item0 label='a' />\n            <Item1 label='b' />\n            <Item2 label='c' />\n        </View>\n    )\n}\n",
        &[
            ("PARAMS_IMPORT", params_import),
            ("IMPORTS", &imports),
            ("M", &format!("{module:02}")),
            ("PARAMS_USE", params_use),
            ("CLASSES", &classes),
            ("S", &format!("{section:03}")),
            ("P", &position.to_string()),
            ("SUFFIX", suffix),
        ],
    );
    push(files, &format!("{dir}/{name}.tsx"), text);
}

/// Writes the files of the app into `dir` (created when it is missing).
///
/// # Errors
///
/// A file that cannot be written.
pub fn generate_app(dir: &Path, spec: &Spec) -> io::Result<()> {
    for (path, bytes) in app_files(spec) {
        let target = dir.join(path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(target, bytes)?;
    }
    Ok(())
}

/// Copies a directory tree, following links, without any `node_modules` inside it.
fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        if entry.file_name() == "node_modules" {
            continue;
        }
        let target = to.join(entry.file_name());
        if std::fs::metadata(entry.path())?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Adds `node_modules` to the app at `app`: a link to each package of the example's `node_modules` (react,
/// react-native-web, one), a copy of uniwind (its real path must be inside the app, so that its `react` and
/// `react-native-web` resolve from the app) with a link to uniwind's own `node_modules`, and links to Tailwind
/// and to each dependency of uniwind that the uniwind fixture has beside uniwind, not in uniwind's own
/// `node_modules`. The package manager decides where a dependency goes: `culori` and the `@tailwindcss/node`
/// of uniwind (it gives the Tailwind version of the native styles) can be in either place. Both must be
/// installed (`pnpm install --frozen-lockfile` in `example/` and in `crates/ferrobase-build/tests/fixture-uniwind/`).
/// The read rule of the build is not changed: the links are judged on their canonical paths, as for any app.
///
/// # Errors
///
/// A missing installed package, a `package.json` of uniwind that cannot be read, or a file that cannot be
/// written.
pub fn link_node_modules(app: &Path, repo_root: &Path) -> io::Result<()> {
    let modules = app.join("node_modules");
    std::fs::create_dir_all(&modules)?;
    for entry in std::fs::read_dir(repo_root.join("example/node_modules"))? {
        let entry = entry?;
        std::os::unix::fs::symlink(entry.path(), modules.join(entry.file_name()))?;
    }
    let fixture: PathBuf = repo_root.join("crates/ferrobase-build/tests/fixture-uniwind/node_modules");
    let uniwind = fixture.join("uniwind");
    copy_tree(&uniwind, &modules.join("uniwind"))?;
    std::os::unix::fs::symlink(uniwind.join("node_modules"), modules.join("uniwind/node_modules"))?;
    let manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(uniwind.join("package.json"))?)?;
    let dependencies = manifest["dependencies"].as_object().into_iter().flat_map(|map| map.keys().cloned());
    let beside = dependencies.filter(|name| !uniwind.join("node_modules").join(name).exists());
    for name in std::iter::once("tailwindcss".to_string()).chain(beside) {
        let link = modules.join(&name);
        if link.exists() {
            continue;
        }
        if !fixture.join(&name).exists() {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("{} is not installed", fixture.join(&name).display())));
        }
        if let Some(scope) = link.parent().filter(|dir| *dir != modules) {
            if scope.is_symlink() {
                // A link into the scope directory would write into the example's `node_modules`.
                return Err(io::Error::other(format!("{} is a link from example/node_modules; cannot add {name}", scope.display())));
            }
            std::fs::create_dir_all(scope)?;
        }
        std::os::unix::fs::symlink(fixture.join(&name), link)?;
    }
    Ok(())
}
