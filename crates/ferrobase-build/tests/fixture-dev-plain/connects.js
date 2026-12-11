(globalThis.__runs ??= []).push('connects.js');

// As `@ferrobase/client` does when it opens a sync connection (spec 11, "The sync connection").
globalThis.__ferrobase_dev_connection__?.();

export const connects = ' connects 1';
