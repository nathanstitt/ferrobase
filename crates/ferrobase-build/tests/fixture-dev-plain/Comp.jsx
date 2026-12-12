import { useLabel } from './hook.js';

(globalThis.__runs ??= []).push('Comp.jsx');

export function Comp() {
    return useLabel();
}
