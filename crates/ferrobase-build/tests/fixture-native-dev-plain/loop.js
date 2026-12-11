// Each closure made in the loop must read the value of its own turn: Hermes gives a `let` of a loop one binding for all
// turns unless the lowering step ran.
export function loopValues() {
    const fns = [];
    for (let i = 0; i < 3; i++) fns.push(() => i);
    return fns.map((fn) => fn());
}

// A module is strict code (ESM): a plain call gives `this` undefined, also after the lowering step.
export function strictThis() {
    return (function () {
        return this === undefined;
    })();
}
