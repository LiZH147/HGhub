import assert from "node:assert/strict";
import { AssetPool } from "../src/plugins/assetPool.ts";
import type { ImageRef } from "../src/plugins/protocol.ts";

const img = (id: string) => ({ url: "https://example.com/" + id + ".jpg" } as unknown as ImageRef);
const tick = async () => { for (let i = 0; i < 4; i++) await new Promise(r => setTimeout(r, 0)); };

function harness() {
  const calls: { pluginId: string; assets: ImageRef[] }[] = [];
  const released: string[] = [];
  let seq = 0;
  const pool = new AssetPool({
    prepare: async (pluginId, assets) => {
      const id = "s" + (++seq);
      calls.push({ pluginId, assets });
      return { sessionId: id, urls: assets.map(a => "local:" + (typeof a === "string" ? a : (a as { url: string }).url)) };
    },
    release: id => { released.push(id); },
  });
  return { pool, calls, released };
}

// 1. Fifty one-image subscribers in one render batch share a single host session.
{
  const { pool, calls, released } = harness();
  const latest = new Map<number, string[]>();
  const offs = Array.from({ length: 50 }, (_, i) => pool.subscribe("p1", [img("c" + i)], urls => latest.set(i, urls)));
  await tick();
  assert.equal(calls.length, 1, "50 cards coalesce into one assets.prepare call");
  assert.equal(calls[0].assets.length, 50);
  assert.equal(latest.get(17)?.[0], "local:https://example.com/c17.jpg", "urls stay aligned to each caller position");
  offs.slice(0, 49).forEach(off => off());
  assert.deepEqual(released, [], "shared session survives until its last holder leaves");
  offs[49]();
  assert.deepEqual(released, ["s1"]);
}

// 2. Same cover mounted twice is served from cache without a new session.
{
  const { pool, calls, released } = harness();
  let u1: string[] = [], u2: string[] = [];
  const off1 = pool.subscribe("p1", [img("shared")], u => { u1 = u; });
  await tick();
  const off2 = pool.subscribe("p1", [img("shared")], u => { u2 = u; });
  await tick();
  assert.equal(calls.length, 1);
  assert.deepEqual(u1, u2);
  off1();
  assert.deepEqual(released, [], "second subscriber keeps the session alive");
  off2();
  assert.deepEqual(released, ["s1"]);
}

// 3. Different pluginIds never share a session; >200 unique images split into chunks of 200.
{
  const { pool, calls } = harness();
  const a = pool.subscribe("p1", Array.from({ length: 250 }, (_, i) => img("a" + i)), () => {});
  const b = pool.subscribe("p2", [img("b1")], () => {});
  await tick();
  assert.equal(calls.filter(c => c.pluginId === "p1").length, 2, "250 images split into 200 + 50");
  assert.equal(calls.filter(c => c.pluginId === "p2").length, 1);
  a(); b();
}

// 4. Unsubscribe before flush cancels the work; unsubscribe mid-flight releases late results.
{
  const { pool, calls } = harness();
  const off = pool.subscribe("p1", [img("early")], () => {});
  off();
  await tick();
  assert.equal(calls.length, 0, "nothing is prepared for a subscriber already unmounted");

  let finish!: (v: { sessionId: string; urls: string[] }) => void;
  const released: string[] = [];
  const late = new AssetPool({
    prepare: () => new Promise(resolve => { finish = resolve; }),
    release: id => { released.push(id); },
  });
  const off2 = late.subscribe("p1", [img("late")], () => {});
  await tick();
  off2();
  finish({ sessionId: "late-s", urls: ["local:late"] });
  await tick();
  assert.deepEqual(released, ["late-s"], "late response with no remaining holder is released immediately");
}

console.log("AssetPool: shared batching, refcount release, dedupe, chunking and unmount races passed");