import { core, defineSchema } from '@ferrobase/client/schema'

// The core collections, which every app has. They are defined once, in the schema builder (`core`), so that an
// app's rule can name them with exists.
export default defineSchema(core)
