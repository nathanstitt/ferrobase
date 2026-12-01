import { coreSchema } from '@ferrobase/client/schema'

// The core collections, which every app has. They are defined once, in the schema builder (`core`, compiled as
// `coreSchema`), so that an app's rule can name them with exists and an app can subscribe to them with types.
export default coreSchema
