import { cycle1 } from './cycle1.js';

(globalThis.__runs ??= []).push('cycle2.js');

export const cycle2 = 'cycle2';
export const both = () => cycle2 + cycle1;
