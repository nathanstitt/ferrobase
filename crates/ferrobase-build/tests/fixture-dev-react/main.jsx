// The entry of a plain dev build with Fast Refresh (tests/dev_runtime.rs): a component of app code. The refresh runtime
// is not in the build: the test runs the refresh script first, as the dev page does (spec 22).
import { Comp } from './Comp.jsx'

;(globalThis.__runs ??= []).push('main.jsx')

export const comp = Comp
