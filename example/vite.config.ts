import { one } from 'one/vite'
import type { UserConfig } from 'vite'

export default {
    plugins: [
        one({
            web: { defaultRenderMode: 'spa' },
            native: { app: { name: 'FerrobaseExample' } },
        }),
    ],
} satisfies UserConfig
