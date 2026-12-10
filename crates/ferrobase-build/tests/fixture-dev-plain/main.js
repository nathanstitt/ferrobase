import { a } from './a.js';
import { b } from './b.js';
import { cycle1 } from './cycle1.js';

(globalThis.__runs ??= []).push('main.js');

export const values = [a, b, cycle1];
export const later = () => import('./lazy.js');
