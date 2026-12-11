// The entry of a plain dev build with Fast Refresh (tests/dev_runtime.rs): the preamble first, as the virtual entry of
// an app has it, then a component of app code.
import 'virtual:ferrobase-preamble'
import { Comp } from './Comp.jsx'

;(globalThis.__runs ??= []).push('main.jsx')

export const comp = Comp
