import assert from "node:assert/strict";
import { movedBefore, moveItemByDirection, reorderItem } from "../src/plugins/pluginOrder.ts";

// Keyboard ArrowUp (-1) and ArrowDown (+1) actually move items in both directions.
assert.deepEqual(moveItemByDirection(["a", "b", "c"], "b", -1), ["b", "a", "c"]);
assert.deepEqual(moveItemByDirection(["a", "b", "c"], "b", 1), ["a", "c", "b"]);
assert.deepEqual(moveItemByDirection(["a", "b", "c"], "c", -1), ["a", "c", "b"]);
assert.deepEqual(moveItemByDirection(["a", "b", "c"], "a", 1), ["b", "a", "c"]);

// Boundaries and missing IDs remain no-ops.
assert.deepEqual(moveItemByDirection(["a", "b", "c"], "a", -1), ["a", "b", "c"]);
assert.deepEqual(moveItemByDirection(["a", "b", "c"], "c", 1), ["a", "b", "c"]);
assert.deepEqual(moveItemByDirection(["a", "b", "c"], "missing", 1), ["a", "b", "c"]);

// Drag before / after target.
assert.deepEqual(movedBefore(["a", "b", "c"], "c", "a"), ["c", "a", "b"]);
assert.deepEqual(reorderItem(["a", "b", "c"], "a", "c", true), ["b", "c", "a"]);
assert.deepEqual(reorderItem(["a", "b", "c"], "a", "a", true), ["a", "b", "c"]);
