// Each closure made in the loop must read the value of its own turn: Hermes gives a `let` of a loop one binding for all
// turns unless the lowering step ran.
export function loopValues() {
    const fns = [];
    for (let i = 0; i < 3; i++) fns.push(() => i);
    return fns.map((fn) => fn());
}

// The module accepts its own update, so a patch of it runs it again with no reload (the patch test of the VM).
if (import.meta.hot) import.meta.hot.accept();

// The strict mode of a module: true when a plain call gives `this` undefined. The lowering step adds no strict mode, as
// the production IIFE adds none (Review 7, item 1), so the tests expect `sloppy`.
export function strictThis() {
    return (function () {
        return this === undefined;
    })();
}
