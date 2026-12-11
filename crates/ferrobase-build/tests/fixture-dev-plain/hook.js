(globalThis.__runs ??= []).push('hook.js');

export function useLabel() {
    return 'label 1';
}
