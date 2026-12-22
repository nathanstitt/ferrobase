import { ferrobaseSchema } from '@ferrobase/client/schema'

// The core collections, which every app has: the built-in schema `ferrobase`. They are defined once, in the schema
// builder (`ferrobaseTables`, compiled as `ferrobaseSchema`), so that an app's rule can name them with exists and an
// app can subscribe to them with types.
export default ferrobaseSchema
