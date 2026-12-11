import { a } from './a.js';
import { b } from './b.js';
import { cycle1 } from './cycle1.js';
import { Comp } from './Comp.jsx';
import { LIMIT, Mixed } from './Mixed.jsx';

(globalThis.__runs ??= []).push('main.js');

export const values = [a, b, cycle1, Comp, Mixed, LIMIT];
export const later = () => import('./lazy.js');
