// A public file field with a thumbnail size: the thumbnail route and server code read it with no user.
import { and, collection, defineSchema, file } from '@ferrobase/client/schema'

const open = {
    read: () => and(),
    create: () => and(),
    update: () => and(),
    delete: () => and(),
}

export default defineSchema({
    pics: collection({
        fields: {
            image: file({ public: true, thumbs: ['64x64'] }),
        },
        rules: open,
    }),
})
