import assert from "node:assert/strict";
import { registerBackHandler, runBack, setBackHandler } from "../src/back.ts";

const calls: string[] = [];

// Lower-priority or earlier layer must be tried when the top layer declines (returns false).
const unA = registerBackHandler(() => { calls.push("lower"); return true; }, 0);
const unB = registerBackHandler(() => { calls.push("top-decline"); return false; }, 10);
setBackHandler(() => { calls.push("fallback"); return true; });

assert.equal(runBack(), true);
assert.deepEqual(calls, ["top-decline", "lower"]);

// Same priority: LIFO order with fallthrough.
calls.length = 0;
unB();
const unC = registerBackHandler(() => { calls.push("same-decline"); return false; }, 0);
assert.equal(runBack(), true);
assert.deepEqual(calls, ["same-decline", "lower"]);

// minPriority skips lower-priority layers and fallback when > 0.
calls.length = 0;
assert.equal(runBack(10), false);
assert.deepEqual(calls, []);

// Fallback runs when all matching layers decline.
calls.length = 0;
unA();
assert.equal(runBack(), true);
assert.deepEqual(calls, ["same-decline", "fallback"]);

unC();
setBackHandler(null);
