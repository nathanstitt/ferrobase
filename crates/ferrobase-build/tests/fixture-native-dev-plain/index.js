// The entry of the plain fixture of fact N2 (tests/native_dev_facts.rs): it runs in the Hermes VM after the lowering
// step and prints one line with `print`: the values of the loop closures, the value of a dynamic import, the name of a
// class, the default export through React.lazy, and whether module code is strict.
import { lazy } from 'react';
import Klass from './klass.js';
import { loopValues, strictThis } from './loop.js';

async function main() {
    const loops = loopValues().join(',');
    const imported = await import('./lazy.js');
    const part = lazy(() => import('./lazy.js'));
    let lazyDefault;
    try {
        lazyDefault = part._init(part._payload);
    } catch (thenable) {
        await thenable;
        lazyDefault = part._init(part._payload);
    }
    const strict = strictThis() ? 'strict' : 'sloppy';
    print(loops + ' ' + imported.value + ' ' + Klass.name + ' ' + lazyDefault + ' ' + strict);
}

main().catch((error) => print('error ' + ((error && error.stack) || error)));
