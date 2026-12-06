// The artifact step of uniwind's build code, which the web entry and the native entry share (`uniwind.rs`,
// `UniwindRun::artifact`). `@` is `node_modules/uniwind/src`.
import { buildCSS } from '@/bundler/artifacts/css'
import { UniwindBundlerConfig } from '@/bundler/config'

let config

// uniwind's bundler config of the last artifact call: what the later steps of a run read.
export const bundlerConfig = () => config

// What uniwind's Vite plugin (`buildStart`) and Metro transformer do first (`generateArtifacts`): the
// `uniwind.css` artifact with the theme variants of the CSS entry, written to memory. With no platform the
// config is the Vite plugin's, else the Metro transformer's for that platform. The `.d.ts` file is not
// made: it is for the editor, not the build. Returns the platform of uniwind's config, which the host checks.
globalThis.__uniwindArtifact = async (cssEntryFile, extraThemes, artifactPath, platform) => {
    const options = { cssEntryFile, extraThemes: JSON.parse(extraThemes) }
    config =
        platform == null
            ? UniwindBundlerConfig.fromViteConfig(options)
            : UniwindBundlerConfig.fromMetroConfig(options, platform)
    await buildCSS(config.themes, cssEntryFile, artifactPath)
    return config.platform
}
