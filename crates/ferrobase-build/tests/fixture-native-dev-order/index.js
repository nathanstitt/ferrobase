// The entry of the run-order fixture of fact N4 (tests/native_dev_facts.rs). Each module of this directory adds its
// name to `globalThis.__order` when it runs: the preamble must run `injectIntoGlobalHook` before React Native.
import 'react-native';

(globalThis.__order = globalThis.__order || []).push('entry');
