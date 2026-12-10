import { cycle2 } from './cycle2.js';

(globalThis.__runs ??= []).push('cycle1.js');

export const cycle1 = 'cycle1';
export const both = () => cycle1 + cycle2;
