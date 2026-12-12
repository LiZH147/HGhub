import assert from "node:assert/strict";
import { compareVersions } from "../src/appUpdates.ts";

assert.equal(compareVersions("1.0.0", "1.0.0-beta.1") > 0, true);
assert.equal(compareVersions("1.0.0-beta.2", "1.0.0-beta.1") > 0, true);
assert.equal(compareVersions("1.0.0-beta.10", "1.0.0-beta.2") > 0, true);
assert.equal(compareVersions("1.0.0-rc.1", "1.0.0-beta.9") > 0, true);
assert.equal(compareVersions("1.0.0+build.2", "1.0.0+build.1"), 0);
assert.equal(compareVersions("1.2.0", "1.1.9") > 0, true);
assert.equal(compareVersions("1.0.0", "1.0.0"), 0);
