// Entry of the QuickJS bundle: uniwind's own compile pipeline, from its source.
import { UniwindBundlerConfig } from '@/bundler/config'
import { compileCSS } from '@/bundler/css-compiler'

globalThis.__uniwindCompile = async (platform, cssEntryFile) => {
    const config = UniwindBundlerConfig.fromMetroConfig({ cssEntryFile }, platform)
    const code = await compileCSS(config, () => {})
    return JSON.stringify({ code, themes: config.stringifiedThemes })
}
