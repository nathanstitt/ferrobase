(globalThis.__runs ??= []).push('leaf.js');

export const leaf = 'leaf 1';

import.meta.hot.dispose((data) => {
    data.n = (data.n ?? 0) + 1;
});
