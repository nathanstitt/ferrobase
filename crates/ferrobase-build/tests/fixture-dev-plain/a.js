import { leaf } from './leaf.js';

(globalThis.__runs ??= []).push('a.js');

export const a = 'a' + leaf;

import.meta.hot.accept();
