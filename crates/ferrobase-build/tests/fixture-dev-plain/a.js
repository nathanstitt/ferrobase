import { leaf } from './leaf.js';
import { connects } from './connects.js';

(globalThis.__runs ??= []).push('a.js');
(globalThis.__aData ??= []).push(import.meta.hot.data.n ?? null);

export const a = 'a' + leaf + connects;

import.meta.hot.dispose((data) => {
    data.n = (data.n ?? 0) + 1;
});
import.meta.hot.accept();
