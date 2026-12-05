// The globals of a React Native app, for the second run of the client suite (lesson 14 of the keys spec, section 21:
// pbtsdb failed in React Native on `AbortSignal.any`). vitest.react-native.config.ts loads this file before each test
// file.
//
// - `AbortController` and `AbortSignal` are those of the `abort-controller` package, the polyfill that React Native
//   installed before it had its own: no `AbortSignal.any`, no `AbortSignal.timeout`, no `reason`, no `throwIfAborted`.
//   (React Native 0.88 has its own AbortSignal with `any` and `timeout`; the older polyfill is the lower bound.)
// - No `reportError` and no `structuredClone`: React Native has neither.
//
// Not covered: the other globals stay those of Node. The client tests run on Node's `WebSocket` (React Native has its
// own), Node's `crypto.getRandomValues` (React Native needs a polyfill such as react-native-get-random-values),
// `TextEncoder`, `queueMicrotask`, `setImmediate` and Node's timers. This run shows only that the client needs no
// `AbortSignal.any`, `AbortSignal.timeout`, `reason`, `throwIfAborted`, `reportError` or `structuredClone`.
import { AbortController as PolyfillController, AbortSignal as PolyfillSignal } from 'abort-controller'

Object.defineProperty(globalThis, 'AbortController', { value: PolyfillController, configurable: true, writable: true })
Object.defineProperty(globalThis, 'AbortSignal', { value: PolyfillSignal, configurable: true, writable: true })
Reflect.deleteProperty(globalThis, 'reportError')
Reflect.deleteProperty(globalThis, 'structuredClone')
