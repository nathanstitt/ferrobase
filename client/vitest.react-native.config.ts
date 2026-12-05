import { defineConfig, mergeConfig } from 'vitest/config'
import base from './vitest.config.ts'

// The client suite one time more with the globals of React Native (tests/react-native-globals.ts). Its results go to
// a file of their own.
export default mergeConfig(
    base,
    defineConfig({
        test: {
            setupFiles: ['tests/react-native-globals.ts'],
            outputFile: { junit: '.vitest/results-react-native.xml' },
        },
    })
)
